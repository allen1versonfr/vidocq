//! One scan of a folder: lists the files, finds identical copies, look-alike photos and videos, and suggests which
//! copy to keep.
//!   - Two copies in the same subfolder: keep one.
//!   - Copies in different subfolders: keep the one in the oldest subfolder.
//!
//! Identical copies are safe to merge automatically. Look-alikes are only ever suggested.

use crate::cache::Cache;
use crate::meta::{self, Meta};
use crate::{activity, decode, par_progress, photos, videos, Progress};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const TRASH_NAME: &str = "_duplicates";
pub const TMP_MARK: &str = ".cleansweep-tmp";

#[derive(Clone)]
pub struct Folder {
    pub path: PathBuf,
    /// (date of the oldest photo or video inside, creation time): smaller is older.
    pub age: (f64, f64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Exact,
    Similar,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Exact => "exact",
            Kind::Similar => "similar",
        }
    }
}

/// Sets are sorted into piles, so that like is decided with like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pile {
    /// Identical files of at least BIG bytes each.
    Big,
    SamePhotos,
    SameVideos,
    SameFiles,
    Resized,
    Turned,
    Cropped,
    Edited,
    Videos,
}

pub const BIG: u64 = 100 << 20;

impl Pile {
    pub fn name(self) -> &'static str {
        match self {
            Pile::Big => "big",
            Pile::SamePhotos => "same photos",
            Pile::SameVideos => "same videos",
            Pile::SameFiles => "same files",
            Pile::Resized => "resized",
            Pile::Turned => "turned",
            Pile::Cropped => "cropped",
            Pile::Edited => "edited",
            Pile::Videos => "videos",
        }
    }
    fn identical(m: &Meta) -> Pile {
        match m.kind.as_str() {
            _ if m.size >= BIG => Pile::Big,
            "image" => Pile::SamePhotos,
            "video" => Pile::SameVideos,
            _ => Pile::SameFiles,
        }
    }
}

/// Where each file can be read. Copies may be removed while look-alikes are still being searched, and then an
/// identical copy stands in.
pub struct Places<'a> {
    files: &'a [PathBuf],
    copies: &'a [Option<Vec<usize>>],
}

impl std::ops::Index<usize> for Places<'_> {
    type Output = PathBuf;
    fn index(&self, f: usize) -> &PathBuf {
        let own = &self.files[f];
        match &self.copies[f] {
            Some(copies) if !own.exists() => copies
                .iter()
                .map(|c| &self.files[*c])
                .find(|p| p.exists())
                .unwrap_or(own),
            _ => own,
        }
    }
}

#[derive(Clone)]
pub struct Group {
    pub kind: Kind,
    pub pile: Pile,
    /// Each entry is one picture's identical copies, preferred first; the first entry is the suggested keeper.
    pub members: Vec<Vec<usize>>,
    pub pixel_diff: u8,
    pub detail: String,
    pub note: String,
}

#[derive(Clone)]
pub struct Scan {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub meta: Vec<Meta>,
    /// Each file's folder, as an index into `folders`.
    pub owner: Vec<usize>,
    pub folders: Vec<Folder>,
    pub groups: Vec<Group>,
    /// Videos that took too long to compare with others. Identical copies of them are still found.
    pub slow: Vec<PathBuf>,
}

pub fn wanted(p: &Path, all_files: bool) -> bool {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    !name.contains(TMP_MARK) && (all_files || meta::is_image(p) || meta::is_video(p))
}

/// The folder that was asked for, if a scan of it makes sense. The problem is in plain words.
pub fn check_folder(folder: &str, all_files: bool) -> Result<PathBuf, String> {
    let root = match dunce::canonicalize(folder) {
        Ok(root) if !folder.is_empty() && root.is_dir() => root,
        _ => {
            return Err(
                "That folder doesn't exist. Choose the folder that holds your subfolders.".into(),
            )
        }
    };
    let top =
        std::fs::read_dir(&root).map_err(|error| format!("That folder can't be read: {error}"))?;
    let useful = |p: PathBuf| {
        p.is_dir() && p.file_name().is_some_and(|name| name != TRASH_NAME)
            || p.is_file() && wanted(&p, all_files)
    };
    if !top.flatten().map(|entry| entry.path()).any(useful) {
        let name = root
            .file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy();
        return Err(format!(
            "{name} has no photos or videos, in it or in its subfolders. Choose the folder that holds them."
        ));
    }
    Ok(root)
}

/// Whether this is one of the folders to leave alone, or inside one. Also when it is only a link to it.
fn left_alone(p: &Path, skip: &[PathBuf]) -> bool {
    if skip.is_empty() {
        return false;
    }
    let real = dunce::canonicalize(p);
    skip.iter()
        .any(|s| p.starts_with(s) || real.as_ref().is_ok_and(|real| real.starts_with(s)))
}

fn walk(dir: &Path, all_files: bool, skip: &[PathBuf], out: &mut Vec<PathBuf>) {
    if left_alone(dir, skip) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs = vec![];
    for e in entries.flatten() {
        let Ok(t) = e.file_type() else { continue };
        let p = e.path();
        if t.is_dir() {
            dirs.push(p);
        } else if wanted(&p, all_files) && p.is_file() {
            out.push(p);
        }
    }
    for d in dirs {
        walk(&d, all_files, skip, out);
    }
}

/// Each top-level subfolder with every wanted file inside it. Files loose in the main folder count as one more
/// folder, the main folder itself.
fn collect(
    root: &Path,
    all_files: bool,
    skip: &[PathBuf],
) -> std::io::Result<Vec<(PathBuf, Vec<PathBuf>)>> {
    let mut top: Vec<PathBuf> = std::fs::read_dir(root)?
        .flatten()
        .map(|e| e.path())
        .collect();
    top.sort_by_cached_key(|p| p.to_string_lossy().to_lowercase());
    let loose: Vec<PathBuf> = top
        .iter()
        .filter(|p| p.is_file() && wanted(p, all_files))
        .cloned()
        .collect();
    let mut out = vec![];
    if !loose.is_empty() {
        out.push((root.to_path_buf(), loose));
    }
    for d in top
        .into_iter()
        .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n != TRASH_NAME))
        .filter(|p| !left_alone(p, skip))
    {
        let mut files = vec![];
        walk(&d, all_files, skip, &mut files);
        out.push((d, files));
    }
    Ok(out)
}

/// SHA-256 of the file, or of its first `limit` bytes (rounded up to whole megabytes, as the Python version did).
/// `checkpoint` is called now and then, and may end the scan.
fn file_hash(path: &Path, limit: Option<u64>, checkpoint: &dyn Fn()) -> std::io::Result<String> {
    let work = activity::working("Comparing every byte", path);
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut read = 0;
    loop {
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        h.update(&buf[..n]);
        read += n as u64;
        work.read(read);
        checkpoint();
        if n < buf.len() || limit.is_some_and(|l| read >= l) {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
    }
}

fn cached_hash(
    path: &Path,
    limit: Option<u64>,
    cache: Option<&Cache>,
    checkpoint: &dyn Fn(),
) -> std::io::Result<String> {
    let kind = limit.map_or("shaall".to_string(), |l| format!("sha{l}"));
    if let Some(h) = cache.and_then(|c| String::from_utf8(c.get(path, &kind)?).ok()) {
        return Ok(h);
    }
    let h = file_hash(path, limit, checkpoint)?;
    if let Some(c) = cache {
        c.put(path, &kind, h.as_bytes());
    }
    Ok(h)
}

/// Split into the sets that share a key, keeping order. Files whose key can't be read are left out: never a duplicate.
fn split<K: std::hash::Hash + Eq>(items: Vec<usize>, keys: Vec<Option<K>>) -> Vec<Vec<usize>> {
    let mut at = HashMap::new();
    let mut out: Vec<Vec<usize>> = vec![];
    for (i, k) in items.into_iter().zip(keys) {
        let Some(k) = k else { continue };
        let n = *at.entry(k).or_insert_with(|| {
            out.push(vec![]);
            out.len() - 1
        });
        out[n].push(i);
    }
    out.retain(|g| g.len() > 1);
    out
}

/// Sets of byte-identical files: same size, then same start, then same full checksum.
fn find_exact(
    files: &[PathBuf],
    meta: &[Meta],
    progress: Progress,
    cache: Option<&Cache>,
) -> Vec<Vec<usize>> {
    let all: Vec<usize> = (0..files.len()).collect();
    let sizes = all
        .iter()
        .map(|i| Some(meta[*i].size).filter(|s| *s > 0))
        .collect();
    let same_size = split(all, sizes);
    let stage = "Comparing identical files";
    par_progress(progress, stage, &same_size, |g| {
        let checkpoint = || progress(stage, 0, same_size.len());
        let hashes = |g: &[usize], limit| {
            g.iter()
                .map(|i| cached_hash(&files[*i], limit, cache, &checkpoint).ok())
                .collect()
        };
        split(g.clone(), hashes(g, Some(64 * 1024)))
            .into_iter()
            .flat_map(|g| {
                let h = hashes(&g, None);
                split(g, h)
            })
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

impl Scan {
    /// Exact copies: one in a subfolder over one loose in the main folder (where unsorted files land), then the
    /// oldest subfolder, the oldest file and the shortest path. Look-alikes: the most pixels first, then the longest
    /// (an untrimmed video), then one that kept its date taken, then as for exact copies.
    pub fn suggested(&self, files: &[usize], kind: Kind) -> usize {
        let base = |a: usize, b: usize| -> Ordering {
            let (fa, fb) = (&self.folders[self.owner[a]], &self.folders[self.owner[b]]);
            let (na, nb) = (
                self.files[a].to_string_lossy(),
                self.files[b].to_string_lossy(),
            );
            (fa.path == self.root)
                .cmp(&(fb.path == self.root))
                .then(fa.age.0.total_cmp(&fb.age.0))
                .then(fa.age.1.total_cmp(&fb.age.1))
                .then(self.meta[a].mtime.total_cmp(&self.meta[b].mtime))
                .then(na.chars().count().cmp(&nb.chars().count()))
                .then(na.cmp(&nb))
        };
        let best = |a: usize, b: usize| -> Ordering {
            let (x, y) = (&self.meta[a], &self.meta[b]);
            let len = |m: &Meta| m.duration.unwrap_or(0.0).round_ties_even();
            y.pixels()
                .cmp(&x.pixels())
                .then(len(y).total_cmp(&len(x)))
                .then(x.taken.is_none().cmp(&y.taken.is_none()))
                .then_with(|| base(a, b))
        };
        files
            .iter()
            .copied()
            .min_by(|a, b| {
                if kind == Kind::Similar {
                    best(*a, *b)
                } else {
                    base(*a, *b)
                }
            })
            .unwrap()
    }

    pub fn age_order(&self, a: usize, b: usize) -> Ordering {
        let (a, b) = (self.folders[a].age, self.folders[b].age);
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    }

    /// The folders these files are in, oldest first.
    pub fn folders_of(&self, files: &[usize]) -> Vec<usize> {
        let mut v: Vec<usize> = files.iter().map(|f| self.owner[*f]).collect();
        v.sort_unstable();
        v.dedup();
        v.sort_by(|a, b| self.age_order(*a, *b));
        v
    }

    pub fn folder_name(&self, f: usize) -> String {
        let p = &self.folders[f].path;
        let name = |p: &Path| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        if *p == self.root {
            format!("{} (main folder)", name(&self.root))
        } else {
            name(p)
        }
    }

    /// One existing file per member (another identical copy if the first was already moved).
    pub fn alive(&self, g: &Group) -> Vec<usize> {
        g.members
            .iter()
            .filter_map(|m| m.iter().copied().find(|f| self.files[*f].exists()))
            .collect()
    }

    pub fn describe(&self, g: &Group, files: &[usize]) -> String {
        let folders = self.folders_of(files);
        let names: Vec<String> = folders.iter().map(|f| self.folder_name(*f)).collect();
        let main = |f: &usize| self.folders[*f].path == self.root;
        let place = match &names[..] {
            [_] if main(&folders[0]) => "the main folder".to_string(),
            [one] => format!("the same subfolder, {one}"),
            [first @ .., last] => {
                let word = if folders.iter().any(main) {
                    "folders"
                } else {
                    "subfolders"
                };
                format!("{} {word}: {} and {last}", names.len(), first.join(", "))
            }
            [] => String::new(),
        };
        let n = files.len();
        if g.kind == Kind::Exact {
            format!("{n} identical copies in {place}")
        } else if self.meta[files[0]].kind == "video" {
            format!("{n} videos in {place}: {}. Check before merging.", g.detail)
        } else {
            format!(
                "{n} look-alike photos in {place}: {}. Check before merging.",
                g.detail
            )
        }
    }

    pub fn rel(&self, f: usize) -> String {
        let p = &self.files[f];
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    }
}

/// Files that are only in an online storage are downloaded when they are read, which looks like being stuck.
#[cfg(windows)]
fn note_files_elsewhere(all: &[(usize, PathBuf)]) {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    let elsewhere = all
        .iter()
        .filter_map(|(_, p)| std::fs::metadata(p).ok())
        .filter(|m| m.file_attributes() & (OFFLINE | RECALL_ON_DATA_ACCESS) != 0)
        .count();
    if elsewhere > 0 {
        activity::note(&format!(
            "CleanSweep: {elsewhere} files are only online, so Windows downloads them first"
        ));
    }
}

pub fn scan(
    root: &Path,
    all_files: bool,
    similar: bool,
    skip: &[PathBuf],
    progress: Progress,
    cache: Option<&Cache>,
) -> std::io::Result<Scan> {
    scan_in_parts(root, all_files, similar, skip, progress, cache, &|_| {})
}

/// Like `scan`, and calls `so_far` once the identical files are known and once the look-alike photos are. Later sets
/// are only ever added after those.
pub fn scan_in_parts(
    root: &Path,
    all_files: bool,
    similar: bool,
    skip: &[PathBuf],
    progress: Progress,
    cache: Option<&Cache>,
    so_far: &dyn Fn(&Scan),
) -> std::io::Result<Scan> {
    let mut s = Scan {
        root: root.into(),
        files: vec![],
        meta: vec![],
        owner: vec![],
        folders: vec![],
        groups: vec![],
        slow: vec![],
    };
    let listed = collect(root, all_files, skip)?;
    let all: Vec<(usize, PathBuf)> = listed
        .iter()
        .enumerate()
        .flat_map(|(n, (_, fs))| fs.iter().map(move |f| (n, f.clone())))
        .collect();
    #[cfg(windows)]
    note_files_elsewhere(&all);
    let metas = par_progress(progress, "Reading metadata", &all, |(_, p)| {
        if let Some(m) = cache.and_then(|c| c.get_json::<Meta>(p, "meta1")) {
            return Some(m);
        }
        let m = meta::read(p).ok()?;
        if let Some(c) = cache {
            c.put_json(p, "meta1", &m);
        }
        Some(m)
    });
    for ((folder, p), m) in all.into_iter().zip(metas) {
        if let Some(m) = m {
            // (A file that vanished between listing and reading is left out.)
            s.files.push(p);
            s.meta.push(m);
            s.owner.push(folder);
        }
    }
    for (n, (path, _)) in listed.into_iter().enumerate() {
        let created = std::fs::metadata(&path)?
            .created()
            .map(meta::seconds)
            .unwrap_or(0.0);
        let dates = s
            .owner
            .iter()
            .zip(&s.meta)
            .filter(|(o, _)| **o == n)
            .map(|(_, m)| m.content_date());
        let oldest = dates.min_by(f64::total_cmp).unwrap_or(created);
        s.folders.push(Folder {
            path,
            age: (oldest, created),
        });
    }
    let names: Vec<String> = s
        .files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    let mut copies: Vec<Option<Vec<usize>>> = vec![None; s.files.len()]; // identical copies, preferred first
    for set in find_exact(&s.files, &s.meta, progress, cache) {
        let ordered = first(s.suggested(&set, Kind::Exact), &set);
        for f in set {
            copies[f] = Some(ordered.clone());
        }
        let pile = Pile::identical(&s.meta[ordered[0]]);
        let members = ordered.into_iter().map(|f| vec![f]).collect();
        s.groups.push(Group {
            kind: Kind::Exact,
            pile,
            members,
            pixel_diff: 0,
            detail: String::new(),
            note: String::new(),
        });
    }
    let same = |f: usize| copies[f].clone().unwrap_or_else(|| vec![f]);

    if similar {
        so_far(&s);
        // One file per distinct picture or video: identical copies are already handled above.
        let distinct = |kind: &str| -> Vec<usize> {
            (0..s.files.len())
                .filter(|f| {
                    s.meta[*f].kind == kind && copies[*f].as_ref().is_none_or(|c| c[0] == *f)
                })
                .collect()
        };
        let (images, clips) = (distinct("image"), distinct("video"));
        let add = |s: &mut Scan, g: Vec<usize>, pixel_diff: u8, detail: String, pile: Pile| {
            let members = first(s.suggested(&g, Kind::Similar), &g)
                .into_iter()
                .map(same)
                .collect();
            s.groups.push(Group {
                kind: Kind::Similar,
                pile,
                members,
                pixel_diff,
                detail,
                note: String::new(),
            });
        };
        let files = s.files.clone();
        let places = Places {
            files: &files,
            copies: &copies,
        };
        let found = photos::find_similar(&images, &places, &names, &mut s.meta, progress, cache);
        for f in images {
            for c in same(f) {
                s.meta[c].shown = s.meta[f].shown;
                s.meta[c].picture_pixels = s.meta[f].picture_pixels;
            }
        }
        for g in found {
            add(&mut s, g.files, g.diff, g.how, g.pile);
        }
        if decode::video_available() && !clips.is_empty() {
            so_far(&s);
            let v = videos::find_same(&clips, &places, progress, cache);
            for (f, px) in v.picture {
                same(f)
                    .into_iter()
                    .for_each(|c| s.meta[c].picture_pixels = Some(px));
            }
            s.slow = v.slow.iter().map(|f| s.files[*f].clone()).collect();
            for (small, big, share) in v.crops {
                let px = (s.meta[big].pixels() as f64 * share) as u64;
                same(small)
                    .into_iter()
                    .for_each(|c| s.meta[c].shown = Some(px));
            }
            for (g, detail) in v.groups {
                add(&mut s, g, 0, detail, Pile::Videos);
            }
        }
    }
    let notes: Vec<String> = s
        .groups
        .iter()
        .map(|g| s.describe(g, &g.members.iter().map(|m| m[0]).collect::<Vec<_>>()))
        .collect();
    for (g, n) in s.groups.iter_mut().zip(notes) {
        g.note = n;
    }
    if let Some(c) = cache {
        c.forget_missing(root, &names.into_iter().collect::<HashSet<_>>());
    }
    Ok(s)
}

fn first(keep: usize, all: &[usize]) -> Vec<usize> {
    std::iter::once(keep)
        .chain(all.iter().copied().filter(|f| *f != keep))
        .collect()
}
