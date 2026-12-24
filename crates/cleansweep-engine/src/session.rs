//! One scan and the decisions made on it, independent of any screen. The JSON it returns is what ui/app.js expects.

use crate::activity::{self, note};
use crate::cache::Cache;
use crate::dates;
use crate::meta::ext;
use crate::remove::{can_recycle, remove_copy, Removed};
use crate::scan::{self, Kind, Scan, TRASH_NAME};
use serde_json::{json, Value};
use std::collections::BTreeMap;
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
}

struct Outcome {
    merged: bool,
    lines: Vec<String>,
    moved: usize,
    freed: u64,
    dry: bool,
    keep: String,
    recycled: usize,
}

impl Outcome {
    fn json(&self) -> Value {
        let mut v = json!({"action": if self.merged { "merged" } else { "skipped" }, "lines": self.lines,
                           "moved": self.moved, "freed": self.freed, "dry": self.dry});
        if self.merged {
            v["keep"] = json!(self.keep);
            v["recycled"] = json!(self.recycled);
        }
        v
    }
}

struct Work {
    scan: Option<Scan>,
    dry_run: bool,
    results: BTreeMap<usize, Outcome>,
}

pub struct Session {
    status: Mutex<Status>,
    work: Mutex<Work>,
    /// False: removed copies always go to _duplicates (used by the tests).
    pub use_bin: bool,
    stop: AtomicBool,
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
            }),
            use_bin,
            stop: AtomicBool::new(false),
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
                scan::scan(&root, all_files, similar, &skip, &progress, store.as_ref())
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
                Ok(mut s) => {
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
                    // Identical files first (across folders, then in one folder), then look-alikes; biggest savings first.
                    let mut groups: Vec<_> = std::mem::take(&mut s.groups)
                        .into_iter()
                        .map(|g| {
                            let one: Vec<usize> = g.members.iter().map(|m| m[0]).collect();
                            let saving: u64 = one[1..].iter().map(|f| s.meta[*f].size).sum();
                            (
                                (
                                    g.kind != Kind::Exact,
                                    s.folders_of(&one).len() < 2,
                                    std::cmp::Reverse(saving),
                                ),
                                g,
                            )
                        })
                        .collect();
                    groups.sort_by_key(|g| g.0);
                    s.groups = groups.into_iter().map(|g| g.1).collect();
                    me.work.lock().unwrap().scan = Some(s);
                    me.status.lock().unwrap().state = "done";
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
        json!({"state": s.state, "stage": s.stage, "done": s.done, "total": s.total, "error": s.error})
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
            let files = s.alive(g);
            let savings: u64 = files.iter().skip(1).map(|f| s.meta[*f].size).sum();
            if g.kind == Kind::Exact {
                exact += 1;
                copies += files.len().saturating_sub(1);
                bytes += savings;
            }
            sets.push(json!({
                "index": i, "kind": g.kind.name(), "media": s.meta[g.members[0][0]].kind, "count": files.len(),
                "first": files.first().map(|f| name(&s.files[*f])).unwrap_or_default(),
                "subs": s.folders_of(&files).into_iter().map(|f| s.folder_name(f)).collect::<Vec<_>>(),
                "savings": savings, "live": files.len() >= 2,
                "result": w.results.get(&i).map(|r| if r.merged { "merged" } else { "skipped" }),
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
        let w = self.work.lock().unwrap();
        let s = w.scan.as_ref().ok_or("Nothing has been scanned yet.")?;
        let g = s.groups.get(i).ok_or("That set doesn't exist.")?;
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
            json!({"index": i, "kind": g.kind.name(), "note": note, "files": out,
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
        let s = w.scan.as_mut().ok_or("Nothing has been scanned yet.")?;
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
            merged: true,
            lines: date_lines(s, keep, &plan, dry)?,
            moved: 0,
            freed: 0,
            dry,
            keep: s.files[keep].to_string_lossy().into_owned(),
            recycled: 0,
        };
        let mut failed = None;
        for f in others {
            let began = std::time::Instant::now();
            let how = if !dry {
                match remove_copy(&s.root, &s.files[f], self.use_bin) {
                    Ok(h) => h,
                    Err(e) => {
                        note(&format!("CleanSweep: a copy couldn't be moved: {e}"));
                        failed = Some(format!("{} couldn't be moved: {e}", s.rel(f)));
                        break;
                    }
                }
            } else if self.use_bin && can_recycle(&s.files[f]) {
                Removed::Recycled
            } else {
                Removed::Moved
            };
            let place = match (how, dry) {
                (Removed::Recycled, true) => "would go to the Recycle Bin".to_string(),
                (Removed::Recycled, false) => "sent to the Recycle Bin".to_string(),
                (Removed::Moved, true) => {
                    format!("would go to {TRASH_NAME} (the Recycle Bin can't keep it)")
                }
                (Removed::Moved, false) => {
                    format!("moved to {TRASH_NAME} (the Recycle Bin can't keep it)")
                }
            };
            out.lines
                .push(format!("{} {place}  (kept {kept})", s.rel(f)));
            if !dry {
                note(&format!(
                    "CleanSweep: copy of {} removed ({how:?}) in {:.1} s",
                    activity::size(s.meta[f].size),
                    began.elapsed().as_secs_f32()
                ));
            }
            out.moved += 1;
            out.freed += s.meta[f].size;
            out.recycled += (how == Removed::Recycled) as usize;
        }
        // What did move is recorded even if a later copy failed.
        let v = out.json();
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
                merged: false,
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
        let mut w = self.work.lock().unwrap();
        let s = w.scan.as_ref().ok_or("Nothing has been scanned yet.")?;
        let todo: Vec<usize> = (0..s.groups.len())
            .filter(|i| {
                s.groups[*i].kind == Kind::Exact
                    && !w.results.contains_key(i)
                    && s.alive(&s.groups[*i]).len() >= 2
            })
            .collect();
        // One set that can't be merged (a file in use, or changed) doesn't stop the rest.
        let errors: Vec<String> = todo
            .into_iter()
            .filter_map(|i| self.merge_in(&mut w, i, |_, f| Ok(f[0])).err())
            .collect();
        if errors.is_empty() {
            Ok(json!({}))
        } else {
            Err(errors.join("\n"))
        }
    }

    pub fn summary(&self) -> Value {
        let w = self.work.lock().unwrap();
        let r = || w.results.values();
        let trash = w.scan.as_ref().map(|s| s.root.join(TRASH_NAME));
        json!({
            "moved": r().map(|r| r.moved).sum::<usize>(), "freed": r().map(|r| r.freed).sum::<u64>(),
            "recycled": r().map(|r| r.recycled).sum::<usize>(), "merged": r().filter(|r| r.merged).count(),
            "skipped": r().filter(|r| !r.merged).count(), "lines": r().flat_map(|r| &r.lines).collect::<Vec<_>>(),
            "dry": w.dry_run, "trash_exists": trash.as_ref().is_some_and(|t| t.exists()),
            "trash": trash.map(|t| t.to_string_lossy().into_owned()).unwrap_or_default(),
        })
    }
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
