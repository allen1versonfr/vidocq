//! One scan and the decisions made on it, independent of any screen. The JSON it returns is what ui/app.js expects.

use crate::activity::{self, note};
use crate::cache::Cache;
use crate::dates;
use crate::meta::ext;
use crate::remove::{can_recycle, remove_copy, Removed};
use crate::scan::{self, Group, Kind, Scan, TRASH_NAME};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Answer = Result<Value, String>;

#[derive(Clone, Default)]
struct Status {
    state: &'static str,
    stage: String,
    done: usize,
    total: usize,
    error: String,
    /// Goes up when more sets are ready to be decided on, also while the scan is still going.
    parts: usize,
}

struct Outcome {
    /// "merged", "skipped" or "deleted"
    action: &'static str,
    lines: Vec<String>,
    moved: usize,
    freed: u64,
    dry: bool,
    keep: String,
    recycled: usize,
}

impl Outcome {
    fn json(&self) -> Value {
        let mut v = json!({"action": self.action, "lines": self.lines,
                           "moved": self.moved, "freed": self.freed, "dry": self.dry});
        if self.action == "merged" {
            v["keep"] = json!(self.keep);
        }
        v["recycled"] = json!(self.recycled);
        v
    }
}

struct Work {
    scan: Option<Scan>,
    dry_run: bool,
    results: BTreeMap<usize, Outcome>,
    /// How many of the scan's sets have been taken over so far.
    taken: usize,
    /// Files that were removed.
    gone: HashSet<usize>,
}

impl Work {
    /// Takes over what a scan has found so far. Sets already here keep their place, because some may be decided.
    fn add(&mut self, found: &Scan) {
        // Identical files first (across folders, then in one folder), then look-alikes; biggest savings first.
        let mut new: Vec<Group> = found.groups[self.taken..].to_vec();
        self.taken = found.groups.len();
        new.sort_by_cached_key(|g| {
            let one: Vec<usize> = g.members.iter().map(|m| m[0]).collect();
            let saving: u64 = one[1..].iter().map(|f| found.meta[*f].size).sum();
            (
                g.kind != Kind::Exact,
                found.folders_of(&one).len() < 2,
                std::cmp::Reverse(saving),
            )
        });
        match &mut self.scan {
            Some(s) => {
                s.groups.extend(new);
                s.slow = found.slow.clone();
                // Only what the search learned: a merge may have changed the rest.
                for (mine, theirs) in s.meta.iter_mut().zip(&found.meta) {
                    mine.shown = theirs.shown;
                    mine.picture_pixels = theirs.picture_pixels;
                }
            }
            None => {
                self.scan = Some(Scan {
                    root: found.root.clone(),
                    files: found.files.clone(),
                    meta: found.meta.clone(),
                    owner: found.owner.clone(),
                    folders: found.folders.clone(),
                    groups: new,
                    slow: found.slow.clone(),
                })
            }
        }
    }
    /// One file that is still there for each picture in the set, without asking the disk.
    fn left(&self, g: &Group) -> Vec<usize> {
        g.members
            .iter()
            .filter_map(|m| m.iter().copied().find(|f| !self.gone.contains(f)))
            .collect()
    }
}

pub struct Session {
    status: Mutex<Status>,
    work: Mutex<Work>,
    /// False: removed copies always go to _duplicates (used by the tests).
    pub use_bin: bool,
    stop: AtomicBool,
    /// Sets done and to do, while many are merged at once.
    batch: Mutex<(usize, usize)>,
}

impl Session {
    pub fn new(use_bin: bool) -> Session {
        Session {
            status: Mutex::new(Status {
                state: "idle",
                ..Default::default()
            }),
            work: Mutex::new(Work {
                scan: None,
                dry_run: true,
                results: BTreeMap::new(),
                taken: 0,
                gone: HashSet::new(),
            }),
            use_bin,
            stop: AtomicBool::new(false),
            batch: Mutex::new((0, 0)),
        }
    }

    // ---------- scanning ----------

    /// Start scanning in the background. False if a scan is already running.
    /// The folders in `skip` are complete paths. Nothing in them is read or changed.
    pub fn start(
        self: &Arc<Self>,
        root: PathBuf,
        all_files: bool,
        similar: bool,
        skip: Vec<PathBuf>,
        cache: Option<PathBuf>,
    ) -> bool {
        {
            let mut s = self.status.lock().unwrap();
            if s.state == "scanning" {
                return false;
            }
            *s = Status {
                state: "scanning",
                stage: "Listing files".into(),
                ..Default::default()
            };
            let mut w = self.work.lock().unwrap();
            w.scan = None;
            w.results.clear();
            w.taken = 0;
            w.gone.clear();
        }
        self.stop.store(false, Ordering::Relaxed);
        let me = self.clone();
        std::thread::spawn(move || {
            let began = std::time::Instant::now();
            note(&format!(
                "CleanSweep: scan started. All kinds of files: {all_files}, look-alikes: {similar}, folders left alone: {}, videos can be read: {}",
                skip.len(),
                crate::decode::video_available()
            ));
            let progress = |stage: &str, done: usize, total: usize| {
                if me.stop.load(Ordering::Relaxed) {
                    // Ends the scan from wherever it is. The catch_unwind below receives it.
                    std::panic::resume_unwind(Box::new("You stopped it.".to_string()));
                }
                let mut s = me.status.lock().unwrap();
                if s.stage != stage {
                    note(&format!(
                        "CleanSweep: {stage}, {total} to do, {} s so far",
                        began.elapsed().as_secs()
                    ));
                }
                if s.stage != stage || done > s.done {
                    (s.stage, s.done, s.total) = (stage.into(), done, total);
                }
            };
            // Without a cache the scan still works, just slower.
            let store = cache.and_then(|c| Cache::open(&c));
            let r = catch_unwind(AssertUnwindSafe(|| {
                scan::scan_in_parts(
                    &root,
                    all_files,
                    similar,
                    &skip,
                    &progress,
                    store.as_ref(),
                    &|found| {
                        me.work.lock().unwrap().add(found);
                        me.status.lock().unwrap().parts += 1;
                        note(&format!(
                            "CleanSweep: {} sets can be decided on already",
                            found.groups.len()
                        ));
                    },
                )
            }));
            drop(store);
            let r = match r {
                Ok(Ok(s)) => Ok(s),
                Ok(Err(e)) => Err(e.to_string()),
                Err(p) => Err(p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "The scan stopped unexpectedly.".into())),
            };
            match r {
                Ok(s) => {
                    let bytes = s.meta.iter().map(|m| m.size);
                    note(&format!(
                        "CleanSweep: scan done in {} s. {} files, {} together, biggest {}. {} sets, {} videos took too long",
                        began.elapsed().as_secs(),
                        s.files.len(),
                        activity::size(bytes.clone().sum()),
                        activity::size(bytes.max().unwrap_or(0)),
                        s.groups.len(),
                        s.slow.len()
                    ));
                    me.work.lock().unwrap().add(&s);
                    let mut status = me.status.lock().unwrap();
                    status.parts += 1;
                    status.state = "done";
                }
                Err(e) => {
                    note(&format!(
                        "CleanSweep: scan ended after {} s: {e}",
                        began.elapsed().as_secs()
                    ));
                    let mut s = me.status.lock().unwrap();
                    (s.state, s.error) = ("error", e);
                }
            }
        });
        true
    }

    /// Ends the scan at the next file, or sooner in a big one.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn status(&self) -> Value {
        let s = self.status.lock().unwrap().clone();
        json!({"state": s.state, "stage": s.stage, "done": s.done, "total": s.total, "error": s.error,
               "parts": s.parts})
    }

    /// The file at `path`, if the current scan found it.
    pub fn knows(&self, path: &Path) -> bool {
        self.work
            .lock()
            .unwrap()
            .scan
            .as_ref()
            .is_some_and(|s| s.files.iter().any(|f| f == path))
    }

    // ---------- reading ----------

    pub fn overview(&self) -> Answer {
        let w = self.work.lock().unwrap();
        let s = w.scan.as_ref().ok_or("Nothing has been scanned yet.")?;
        let (mut sets, mut exact, mut copies, mut bytes) = (vec![], 0, 0, 0);
        for (i, g) in s.groups.iter().enumerate() {
            let files = w.left(g);
            let savings: u64 = files.iter().skip(1).map(|f| s.meta[*f].size).sum();
            if g.kind == Kind::Exact {
                exact += 1;
                copies += files.len().saturating_sub(1);
                bytes += savings;
            }
            sets.push(json!({
                "index": i, "kind": g.kind.name(), "pile": g.pile.name(), "media": s.meta[g.members[0][0]].kind, "count": files.len(),
                "first": files.first().map(|f| name(&s.files[*f])).unwrap_or_default(),
                "subs": s.folders_of(&files).into_iter().map(|f| s.folder_name(f)).collect::<Vec<_>>(),
                "savings": savings, "live": files.len() >= 2,
                "result": w.results.get(&i).map(|r| r.action),
            }));
        }
        Ok(
            json!({"root": s.root.to_string_lossy(), "files": s.files.len(), "folders": s.folders.len(), "sets": sets,
                  "exact_sets": exact, "similar_sets": s.groups.len() - exact, "exact_copies": copies,
                  "exact_bytes": bytes,
                  "slow": s.slow.iter().map(|p| name(p)).collect::<Vec<_>>()}),
        )
    }

    pub fn group(&self, i: usize) -> Answer {
        let mut w = self.work.lock().unwrap();
        let Work { scan, gone, .. } = &mut *w;
        let s = scan.as_ref().ok_or("Nothing has been scanned yet.")?;
        let g = s.groups.get(i).ok_or("That set doesn't exist.")?;
        // Someone may have removed files outside this program.
        gone.extend(
            g.members
                .iter()
                .flatten()
                .filter(|f| !s.files[**f].exists()),
        );
        let files = s.alive(g);
        let keep = if files.len() >= 2 {
            Some(s.suggested(&files, g.kind))
        } else {
            files.first().copied()
        };
        let most = files.iter().map(|f| s.meta[*f].pixels()).max().unwrap_or(0);
        let one_best = files
            .iter()
            .filter(|f| s.meta[**f].pixels() == most)
            .count()
            == 1;
        // The main folder never counts as the oldest: its loose files are only kept when no subfolder has a copy.
        let subs = s.folders_of(&files);
        let main = |f: usize| s.folders[f].path == s.root;
        let oldest =
            (subs.len() > 1).then(|| subs.iter().copied().find(|f| !main(*f)).unwrap_or(subs[0]));
        let out: Vec<Value> = files
            .iter()
            .map(|&f| {
                let (m, sub, rel) = (&s.meta[f], s.owner[f], s.rel(f));
                let inner = s.files[f].strip_prefix(&s.folders[sub].path).unwrap_or(&s.files[f]).to_string_lossy();
                let full = m.full_pixels();
                json!({
                    "path": s.files[f].to_string_lossy(), "rel": rel, "name": name(&s.files[f]),
                    "sub": s.folder_name(sub), "inner": inner, "sub_date": s.folders[sub].age.0,
                    "oldest_sub": Some(sub) == oldest, "kind": m.kind, "size": m.size, "width": m.width,
                    "height": m.height, "cropped": m.shown.is_some(), "duration": m.duration, "taken": m.taken,
                    "camera": m.camera, "mtime": m.mtime, "suggested": Some(f) == keep,
                    // A crop's edge isn't a frame.
                    "bars": m.shown.is_none() && full > 0
                        && m.picture_pixels.is_some_and(|p| p > 0 && (p as f64) < full as f64 * 0.97),
                    "sharpest": g.kind == Kind::Similar && one_best && m.pixels() == most,
                })
            })
            .collect();
        let note = if files.is_empty() {
            String::new()
        } else {
            s.describe(g, &files)
        };
        Ok(
            json!({"index": i, "kind": g.kind.name(), "note": note, "files": out, "every": every_file(s, i)?.len(),
                  "result": w.results.get(&i).map(Outcome::json)}),
        )
    }

    // ---------- deciding ----------

    pub fn set_dry_run(&self, on: bool) {
        let mut w = self.work.lock().unwrap();
        if w.dry_run != on {
            w.dry_run = on;
            // Dry-run decisions were only previews: start the real run from a clean slate.
            w.results.retain(|_, r| !r.dry);
        }
    }

    pub fn merge(&self, i: usize, keep: &str) -> Answer {
        let mut w = self.work.lock().unwrap();
        self.merge_in(&mut w, i, |s, files| {
            files
                .iter()
                .copied()
                .find(|f| s.files[*f] == Path::new(keep))
                .ok_or("That file is no longer in this set.".into())
        })
    }

    fn merge_in(
        &self,
        w: &mut Work,
        i: usize,
        pick: impl Fn(&Scan, &[usize]) -> Result<usize, String>,
    ) -> Answer {
        let dry = w.dry_run;
        let Work { scan, gone, .. } = &mut *w;
        let s = scan.as_mut().ok_or("Nothing has been scanned yet.")?;
        let g = s.groups.get(i).ok_or("That set doesn't exist.")?;
        let exact = g.kind == Kind::Exact;
        let files = s.alive(g);
        let keep = pick(s, &files)?;
        let others: Vec<usize> = files.iter().copied().filter(|f| *f != keep).collect();
        if !dry {
            for f in &files {
                self.unchanged(s, *f, exact)?;
            }
        }
        // Dates first, while the other copies are still in place.
        let plan = dates::plan(keep, &others, &s.meta);
        let kept = s.rel(keep);
        let mut out = Outcome {
            action: "merged",
            lines: date_lines(s, keep, &plan, dry)?,
            moved: 0,
            freed: 0,
            dry,
            keep: s.files[keep].to_string_lossy().into_owned(),
            recycled: 0,
        };
        let mut failed = None;
        for f in others {
            if let Err(e) = self.remove(s, gone, f, &mut out, &format!("  (kept {kept})")) {
                failed = Some(e);
                break;
            }
        }
        // What did move is recorded even if a later copy failed.
        let v = out.json();
        if failed.is_none() || out.moved > 0 {
            w.results.insert(i, out);
        }
        failed.map_or(Ok(v), Err)
    }

    /// Removes one file, or in a dry run only says what would happen.
    fn remove(
        &self,
        s: &Scan,
        gone: &mut HashSet<usize>,
        f: usize,
        out: &mut Outcome,
        why: &str,
    ) -> Result<(), String> {
        let began = std::time::Instant::now();
        let how = if !out.dry {
            remove_copy(&s.root, &s.files[f], self.use_bin).map_err(|e| {
                note(&format!("CleanSweep: a file couldn't be moved: {e}"));
                format!("{} couldn't be moved: {e}", s.rel(f))
            })?
        } else if self.use_bin && can_recycle(&s.files[f]) {
            Removed::Recycled
        } else {
            Removed::Moved
        };
        let place = match (how, out.dry) {
            (Removed::Recycled, true) => "would go to the Recycle Bin".to_string(),
            (Removed::Recycled, false) => "sent to the Recycle Bin".to_string(),
            (Removed::Moved, true) => {
                format!("would go to {TRASH_NAME} (the Recycle Bin can't keep it)")
            }
            (Removed::Moved, false) => {
                format!("moved to {TRASH_NAME} (the Recycle Bin can't keep it)")
            }
        };
        out.lines.push(format!("{} {place}{why}", s.rel(f)));
        if !out.dry {
            gone.insert(f);
            note(&format!(
                "CleanSweep: file of {} removed ({how:?}) in {:.1} s",
                activity::size(s.meta[f].size),
                began.elapsed().as_secs_f32()
            ));
        }
        out.moved += 1;
        out.freed += s.meta[f].size;
        out.recycled += (how == Removed::Recycled) as usize;
        Ok(())
    }

    /// Removes every file in the set, also the copies of a look-alike that are identical to each other.
    pub fn delete_all(&self, i: usize) -> Answer {
        let mut w = self.work.lock().unwrap();
        let dry = w.dry_run;
        let Work { scan, gone, .. } = &mut *w;
        let s = scan.as_ref().ok_or("Nothing has been scanned yet.")?;
        let files = every_file(s, i)?;
        if !dry {
            for f in &files {
                self.unchanged(s, *f, s.groups[i].kind == Kind::Exact)?;
            }
        }
        let mut out = Outcome {
            action: "deleted",
            lines: vec![],
            moved: 0,
            freed: 0,
            dry,
            keep: String::new(),
            recycled: 0,
        };
        let failed = files
            .into_iter()
            .find_map(|f| self.remove(s, gone, f, &mut out, "  (none kept)").err());
        let v = out.json();
        // What did move is recorded even if a later file failed.
        if failed.is_none() || out.moved > 0 {
            w.results.insert(i, out);
        }
        failed.map_or(Ok(v), Err)
    }

    /// Before anything is removed: a file edited since the scan may not be a copy any more.
    fn unchanged(&self, s: &Scan, f: usize, exact: bool) -> Result<(), String> {
        let ok = std::fs::metadata(&s.files[f]).is_ok_and(|m| {
            m.len() == s.meta[f].size
                && (!exact
                    || m.modified()
                        .is_ok_and(|t| (crate::meta::seconds(t) - s.meta[f].mtime).abs() < 1.0))
        });
        ok.then_some(())
            .ok_or_else(|| format!("{} has changed since the scan. Scan again first.", s.rel(f)))
    }

    pub fn skip(&self, i: usize) {
        let mut w = self.work.lock().unwrap();
        let dry = w.dry_run;
        let lines = vec![format!("skipped set {}", i + 1)];
        w.results.insert(
            i,
            Outcome {
                action: "skipped",
                lines,
                moved: 0,
                freed: 0,
                dry,
                keep: String::new(),
                recycled: 0,
            },
        );
    }

    pub fn merge_all_exact(&self) -> Answer {
        self.merge_exact(None)
    }

    /// Merges the identical sets among `sets` that are still open (None: among all). Look-alikes are left alone.
    pub fn merge_exact(&self, sets: Option<&[usize]>) -> Answer {
        let open = || -> Result<Vec<usize>, String> {
            let w = self.work.lock().unwrap();
            let s = w.scan.as_ref().ok_or("Nothing has been scanned yet.")?;
            let wanted = |i: &usize| {
                sets.is_none_or(|sets| sets.contains(i))
                    && s.groups[*i].kind == Kind::Exact
                    && !w.results.contains_key(i)
                    && w.left(&s.groups[*i]).len() >= 2
            };
            Ok((0..s.groups.len()).filter(wanted).collect())
        };
        let todo = open()?;
        // One set that can't be merged (a file in use, or changed) doesn't stop the rest. The work is only held for
        // one set at a time, so a scan that is still going can add to it.
        let merge = |todo: Vec<usize>, done: usize| -> Vec<(usize, String)> {
            let total = todo.len() + done;
            todo.into_iter()
                .enumerate()
                .filter_map(|(n, i)| {
                    *self.batch.lock().unwrap() = (done + n, total);
                    let mut w = self.work.lock().unwrap();
                    let kept = |_: &Scan, f: &[usize]| {
                        f.first().copied().ok_or("Its files are gone.".to_string())
                    };
                    self.merge_in(&mut w, i, kept).err().map(|e| (i, e))
                })
                .collect()
        };
        let all = todo.len();
        let mut errors = merge(todo, 0);
        if !errors.is_empty() {
            // The scan may just have been reading one of them.
            std::thread::sleep(std::time::Duration::from_millis(300));
            let again: Vec<usize> = errors.into_iter().map(|e| e.0).collect();
            let done = all - again.len();
            errors = merge(again, done);
        }
        *self.batch.lock().unwrap() = (0, 0);
        if errors.is_empty() {
            Ok(json!({}))
        } else {
            let mut lines: Vec<String> = errors.into_iter().map(|e| e.1).collect();
            let more = lines.len().saturating_sub(5);
            lines.truncate(5);
            if more > 0 {
                lines.push(format!("And {more} more sets had a problem."));
            }
            Err(lines.join("\n"))
        }
    }

    /// Sets done and to do, while many are merged at once.
    pub fn batch(&self) -> (usize, usize) {
        *self.batch.lock().unwrap()
    }

    pub fn summary(&self) -> Value {
        let w = self.work.lock().unwrap();
        let r = || w.results.values();
        let trash = w.scan.as_ref().map(|s| s.root.join(TRASH_NAME));
        json!({
            "moved": r().map(|r| r.moved).sum::<usize>(), "freed": r().map(|r| r.freed).sum::<u64>(),
            "recycled": r().map(|r| r.recycled).sum::<usize>(), "merged": r().filter(|r| r.action == "merged").count(),
            "deleted": r().filter(|r| r.action == "deleted").count(),
            "skipped": r().filter(|r| r.action == "skipped").count(), "lines": r().flat_map(|r| &r.lines).collect::<Vec<_>>(),
            "dry": w.dry_run, "trash_exists": trash.as_ref().is_some_and(|t| t.exists()),
            "trash": trash.map(|t| t.to_string_lossy().into_owned()).unwrap_or_default(),
        })
    }
}

fn every_file(s: &Scan, i: usize) -> Result<Vec<usize>, String> {
    let g = s.groups.get(i).ok_or("That set doesn't exist.")?;
    let there = g.members.iter().flatten().copied();
    Ok(there.filter(|f| s.files[*f].exists()).collect())
}

fn name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn date_lines(
    s: &mut Scan,
    keep: usize,
    plan: &dates::Plan,
    dry: bool,
) -> Result<Vec<String>, String> {
    if *plan == dates::Plan::default() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    let kept = s.rel(keep);
    if dry {
        if let Some((t, from)) = plan.taken {
            let how = if ["jpg", "jpeg"].contains(&ext(&s.files[keep]).as_str()) {
                "would add it"
            } else {
                "would set its modified date to it (this format can't take a date taken)"
            };
            out.push(format!(
                "{kept} has no date taken: {how}, {}, from {}",
                dates::when(t),
                s.rel(from)
            ));
        }
        if let Some(t) = plan.mtime {
            out.push(format!(
                "would set {kept}'s modified date to {}, the earliest of its copies",
                dates::when(t)
            ));
        }
        return Ok(out);
    }
    let path = s.files[keep].clone();
    let written = dates::apply(&path, plan, &mut s.meta[keep])
        .map_err(|e| format!("{kept}'s date couldn't be set: {e}"))?;
    if let Some((t, from)) = plan.taken {
        out.push(if written {
            format!(
                "added date taken {} to {kept}, from {}",
                dates::when(t),
                s.rel(from)
            )
        } else {
            format!("{kept} can't take a date taken; its modified date is set to it instead")
        });
    }
    if let Some(t) = plan.mtime {
        out.push(format!(
            "set {kept}'s modified date to {}, the earliest of its copies",
            dates::when(t)
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with a photo, its identical copy and a smaller version. Removed again when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let base = std::env::temp_dir().join(format!("vidocq-{name}-{}", std::process::id()));
            for sub in ["new", "old", "small"] {
                std::fs::create_dir_all(base.join(sub)).unwrap();
            }
            let picture = |side: u32| {
                image::RgbImage::from_fn(side, side, |x, y| {
                    let (x, y) = (x as f32 / side as f32, y as f32 / side as f32);
                    let wave = 60.0 * (x * 9.0).sin() + 60.0 * (y * 7.0 + x * 4.0).cos();
                    image::Rgb([(127.0 + wave) as u8, (127.0 - wave) as u8, 90])
                })
            };
            picture(640).save(base.join("old/a.png")).unwrap();
            std::fs::copy(base.join("old/a.png"), base.join("new/a.png")).unwrap();
            picture(320).save(base.join("small/a.png")).unwrap();
            Folder(dunce::canonicalize(base).unwrap())
        }
        fn has(&self, file: &str) -> bool {
            self.0.join(file).exists()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn work(session: &Session, folder: &Folder, early: &dyn Fn()) {
        session.set_dry_run(false);
        let calls = std::cell::Cell::new(0);
        let found = scan::scan_in_parts(&folder.0, false, true, &[], &|_, _, _| {}, None, &|s| {
            session.work.lock().unwrap().add(s);
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                early();
            }
        });
        session.work.lock().unwrap().add(&found.unwrap());
    }

    #[test]
    fn identical_copies_can_go_while_look_alikes_are_searched() {
        let folder = Folder::new("early");
        let session = Session::new(false);
        // The photo that the search would have read is removed, and its copy is kept.
        work(&session, &folder, &|| {
            let keep = folder.0.join("new/a.png");
            let other = session.group(0).unwrap()["files"][0]["path"].clone();
            let keep = if other == keep.to_string_lossy().as_ref() {
                folder.0.join("old/a.png")
            } else {
                keep
            };
            session.merge(0, &keep.to_string_lossy()).unwrap();
        });
        assert!(folder.has("old/a.png") != folder.has("new/a.png"));
        let sets = session.overview().unwrap()["sets"].clone();
        assert_eq!(sets.as_array().unwrap().len(), 2);
        assert_eq!(sets[0]["result"], "merged");
        assert_eq!(
            (&sets[1]["pile"], &sets[1]["count"]),
            (&json!("resized"), &json!(2))
        );
        assert_eq!(
            session.group(1).unwrap()["files"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn deleting_a_set_takes_every_copy() {
        let folder = Folder::new("delete");
        let session = Session::new(false);
        work(&session, &folder, &|| {});
        assert_eq!(session.group(1).unwrap()["every"], 3);
        session.set_dry_run(true);
        assert_eq!(session.delete_all(1).unwrap()["moved"], 3);
        assert!(folder.has("old/a.png"));
        session.set_dry_run(false);
        assert_eq!(session.delete_all(1).unwrap()["moved"], 3);
        for file in ["old/a.png", "new/a.png", "small/a.png"] {
            assert!(!folder.has(file));
            assert!(folder.has(&format!("{TRASH_NAME}/{file}")));
        }
        // The identical pair was part of it, so nothing is left to decide there.
        assert_eq!(session.overview().unwrap()["sets"][0]["live"], false);
        session.merge_all_exact().unwrap();
    }
}
